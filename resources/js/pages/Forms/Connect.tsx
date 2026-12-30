import * as React from 'react';
import { Head, Link, usePage } from '@inertiajs/react';
import {
    AlertCircle,
    CheckCircle2,
    Hash,
    Loader2,
    Mail,
    MoreHorizontal,
    Paperclip,
    Plus,
    Trash2,
    Webhook,
} from 'lucide-react';
import { toast } from 'sonner';
import { EmailRuleSlideout } from '@/components/forms/EmailRuleSlideout';
import { FormWorkspaceHeader } from '@/components/forms/FormWorkspaceHeader';
import { SlackRuleSlideout } from '@/components/forms/SlackRuleSlideout';
import { WebhookRuleSlideout } from '@/components/forms/WebhookRuleSlideout';
import { Button } from '@/components/ui/button';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Switch } from '@/components/ui/switch';
import { useSaveScope } from '@/hooks/useHotkeys';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch, sanitizeRelativeCpPrefix } from '@/lib/csrf';
import type {
    ConditionExprDto,
    ConnectRuleLastDeliveryDto,
    FormConnectConfigDto,
    FormEmailRuleDto,
    FormFieldVariableDto,
    FormSlackRuleDto,
    FormWebhookRuleDto,
    FormWorkspaceHeaderDto,
    MailHealthSummaryDto,
} from '@/types/forms';
import type { SharedPageProps } from '@/types/inertia';

export interface FormConnectProps {
    workspace: FormWorkspaceHeaderDto;
    connect: FormConnectConfigDto;
    fieldVariables: FormFieldVariableDto[];
    mailHealth: MailHealthSummaryDto;
    envStatus: Record<string, boolean>;
    lastDeliveryByRule: Record<string, ConnectRuleLastDeliveryDto>;
    etag: string | null;
}

function summarizeCondition(cond: ConditionExprDto | null | undefined): string | null {
    if (!cond || typeof cond !== 'object') return null;
    const rec = cond as Record<string, unknown>;
    if (Array.isArray(rec.all)) {
        const parts = rec.all
            .map((c) => summarizeCondition(c as ConditionExprDto))
            .filter(Boolean);
        return parts.length > 0 ? parts.join(' & ') : null;
    }
    if (typeof rec.field === 'string') {
        if ('equals' in rec) return `${rec.field} = ${String(rec.equals)}`;
        if ('not_equals' in rec) return `${rec.field} != ${String(rec.not_equals)}`;
        if ('contains' in rec) return `${rec.field} contains ${String(rec.contains)}`;
        if ('truthy' in rec) return `${rec.field} = true`;
    }
    return null;
}

function makeRuleId(prefix: string): string {
    return `${prefix}_${Math.random().toString(36).slice(2, 8)}`;
}

function normalizeConnect(
    raw?: Partial<FormConnectConfigDto> | null,
): FormConnectConfigDto {
    return {
        emails: Array.isArray(raw?.emails) ? raw.emails : [],
        slack: Array.isArray(raw?.slack) ? raw.slack : [],
        webhooks: Array.isArray(raw?.webhooks) ? raw.webhooks : [],
    };
}

/**
 * Form Connect tab (`T11.7`), implementing Paraframe `F6` (`frame:vdmhdtsajp`) and
 * `F7` (`frame:qdyu0to0bt`):
 * - Single centered `max-w-[880px]` column with Email notifications, Slack, and Webhooks sections
 * - Mailer health badge + Settings link, coral enable switches, one-click Test, Edit slideouts
 * - Never writes or exposes raw secrets (env var names + configured status booleans only)
 */
export default function FormConnect({
    workspace,
    connect: initialConnect,
    fieldVariables,
    mailHealth,
    envStatus: initialEnvStatus,
    lastDeliveryByRule,
    etag: initialEtag,
}: FormConnectProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = sanitizeRelativeCpPrefix(page.props.brand?.cpPrefix ?? '/cp');

    const [connect, setConnect] = React.useState<FormConnectConfigDto>(() =>
        normalizeConnect(initialConnect),
    );
    const [envStatus, setEnvStatus] = React.useState<Record<string, boolean>>(
        initialEnvStatus ?? {},
    );
    const [etag, setEtag] = React.useState<string | null>(initialEtag);
    const [dirty, setDirty] = React.useState(false);
    const [saving, setSaving] = React.useState(false);
    const [testingKey, setTestingKey] = React.useState<string | null>(null);

    const [editingEmail, setEditingEmail] = React.useState<{
        rule: FormEmailRuleDto;
        isNew: boolean;
    } | null>(null);
    const [editingSlack, setEditingSlack] = React.useState<{
        rule: FormSlackRuleDto;
        isNew: boolean;
    } | null>(null);
    const [editingWebhook, setEditingWebhook] = React.useState<{
        rule: FormWebhookRuleDto;
        isNew: boolean;
    } | null>(null);

    const persistConnect = React.useCallback(
        async (nextConnect: FormConnectConfigDto) => {
            if (!workspace.canManage) return false;
            setSaving(true);
            try {
                const resp = await cpFetch(`${cpPrefix}/forms/${workspace.handle}/connect`, {
                    method: 'PUT',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({
                        connect: nextConnect,
                        expectedEtag: etag,
                    }),
                });
                const data = (await resp.json().catch(() => ({}))) as {
                    ok?: boolean;
                    etag?: string;
                    connect?: FormConnectConfigDto;
                    envStatus?: Record<string, boolean>;
                    message?: string;
                    errors?: Record<string, string[] | string>;
                };
                if (!resp.ok) {
                    const firstErr = data.errors
                        ? Object.values(data.errors)
                              .flatMap((v) => (Array.isArray(v) ? v : [v]))
                              .find(Boolean)
                        : undefined;
                    toast.error(firstErr ?? data.message ?? 'Could not save Connect settings.');
                    return false;
                }
                if (data.etag) setEtag(data.etag);
                if (data.connect) setConnect(normalizeConnect(data.connect));
                if (data.envStatus) setEnvStatus(data.envStatus);
                setDirty(false);
                toast.success('Connect settings saved.');
                return true;
            } catch {
                toast.error('Network error while saving Connect settings.');
                return false;
            } finally {
                setSaving(false);
            }
        },
        [cpPrefix, etag, workspace.canManage, workspace.handle],
    );

    useSaveScope({
        scopeId: `form-connect:${workspace.handle}`,
        isDirty: dirty,
        isSaving: saving,
        enabled: workspace.canManage,
        onSave: async () => {
            await persistConnect(connect);
        },
    });

    const runTestRule = async (channel: 'email' | 'slack' | 'webhook', ruleId: string) => {
        const key = `${channel}:${ruleId}`;
        setTestingKey(key);
        try {
            const resp = await cpFetch(`${cpPrefix}/forms/${workspace.handle}/connect/test`, {
                method: 'POST',
                headers: buildJsonHeaders(),
                body: JSON.stringify({ channel, ruleId }),
            });
            const data = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
            };
            if (!resp.ok) {
                toast.error(data.message ?? 'Test delivery failed.');
                return;
            }
            toast.success(data.message ?? 'Test delivery succeeded.');
        } catch {
            toast.error('Network error while sending test delivery.');
        } finally {
            setTestingKey(null);
        }
    };

    const handleSaveEmailRule = (savedRule: FormEmailRuleDto) => {
        const next: FormConnectConfigDto = {
            ...connect,
            emails: editingEmail?.isNew
                ? [...connect.emails, savedRule]
                : connect.emails.map((r) => (r.id === savedRule.id ? savedRule : r)),
        };
        setConnect(next);
        setEditingEmail(null);
        setDirty(true);
        void persistConnect(next);
    };

    const handleSaveSlackRule = (savedRule: FormSlackRuleDto) => {
        const next: FormConnectConfigDto = {
            ...connect,
            slack: editingSlack?.isNew
                ? [...connect.slack, savedRule]
                : connect.slack.map((r) => (r.id === savedRule.id ? savedRule : r)),
        };
        setConnect(next);
        setEditingSlack(null);
        setDirty(true);
        void persistConnect(next);
    };

    const handleSaveWebhookRule = (savedRule: FormWebhookRuleDto) => {
        const next: FormConnectConfigDto = {
            ...connect,
            webhooks: editingWebhook?.isNew
                ? [...connect.webhooks, savedRule]
                : connect.webhooks.map((r) => (r.id === savedRule.id ? savedRule : r)),
        };
        setConnect(next);
        setEditingWebhook(null);
        setDirty(true);
        void persistConnect(next);
    };

    return (
        <StudioLayout
            activeSection="forms"
            customTopBar={(helpers) => (
                <FormWorkspaceHeader
                    workspace={workspace}
                    activeTab="connect"
                    helpers={helpers}
                    onSave={() => void persistConnect(connect)}
                    saving={saving}
                    dirty={dirty}
                />
            )}
        >
            <Head title={`${workspace.title} · Connect`} />

            <div className="mx-auto w-full max-w-[880px] space-y-5 px-4 py-6 sm:px-6">
                {/* 1. Email notifications (`F6`) */}
                <section className="overflow-hidden rounded-xl border border-border bg-surface">
                    <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border px-5 py-3.5">
                        <div className="flex items-center gap-2.5">
                            <Mail className="h-4 w-4 text-ink-muted" strokeWidth={1.75} aria-hidden="true" />
                            <h2 className="text-[14px] font-semibold text-ink">
                                Email notifications
                            </h2>
                            <span className="rounded bg-subtle px-2 py-0.5 text-[11.5px] font-medium text-ink-secondary">
                                {mailHealth?.displayLabel ||
                                    `${mailHealth?.driver ?? 'log'} · queued`}
                            </span>
                            <Link
                                href={`${cpPrefix}/settings`}
                                className="text-[12px] font-medium text-ink-muted underline decoration-border underline-offset-4 hover:text-ink"
                            >
                                Settings
                            </Link>
                        </div>

                        {workspace.canManage && (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                className="h-8 gap-1.5"
                                onClick={() =>
                                    setEditingEmail({
                                        isNew: true,
                                        rule: {
                                            id: makeRuleId('email'),
                                            name: 'Team notification',
                                            enabled: true,
                                            to: [],
                                            cc: [],
                                            bcc: [],
                                            reply_to: '{email}',
                                            subject: `New ${workspace.title} submission`,
                                            body_mode: 'summary',
                                            attach_files: false,
                                            max_attachment_mb: 10,
                                            send_when: null,
                                        },
                                    })
                                }
                            >
                                <Plus className="h-3.5 w-3.5" aria-hidden="true" />
                                <span>Add email</span>
                            </Button>
                        )}
                    </div>

                    {connect.emails.length === 0 ? (
                        <div className="px-5 py-7 text-center text-[13px] text-ink-muted">
                            No email notifications configured yet. Add an admin alert or visitor
                            auto-responder.
                        </div>
                    ) : (
                        <div className="divide-y divide-border">
                            {connect.emails.map((rule) => {
                                const condLabel = summarizeCondition(rule.send_when);
                                const isTesting = testingKey === `email:${rule.id}`;
                                return (
                                    <div
                                        key={rule.id}
                                        className="flex items-start justify-between gap-4 px-5 py-4"
                                    >
                                        <div className="flex min-w-0 items-start gap-3.5">
                                            <Switch
                                                disabled={!workspace.canManage}
                                                checked={rule.enabled}
                                                onCheckedChange={(checked) => {
                                                    const next = {
                                                        ...connect,
                                                        emails: connect.emails.map((r) =>
                                                            r.id === rule.id
                                                                ? { ...r, enabled: checked }
                                                                : r,
                                                        ),
                                                    };
                                                    setConnect(next);
                                                    setDirty(true);
                                                }}
                                                className="mt-0.5 data-[state=checked]:bg-signal"
                                                aria-label={`Toggle ${rule.name}`}
                                            />
                                            <div className="min-w-0 space-y-1.5">
                                                <div className="flex flex-wrap items-center gap-2">
                                                    <span className="text-[13.5px] font-semibold text-ink">
                                                        {rule.name}
                                                    </span>
                                                    {rule.attach_files && (
                                                        <span className="inline-flex items-center gap-1 rounded bg-subtle px-1.5 py-0.5 text-[11px] font-medium text-ink-secondary">
                                                            <Paperclip className="h-3 w-3" />
                                                            Attach files
                                                        </span>
                                                    )}
                                                </div>
                                                <dl className="grid grid-cols-[72px_1fr] gap-y-1 text-[12.5px]">
                                                    <dt className="text-ink-muted">To</dt>
                                                    <dd className="flex flex-wrap items-center gap-x-3 gap-y-0.5 text-ink">
                                                        <span className="font-mono text-[12px]">
                                                            {rule.to.join(', ') || '—'}
                                                        </span>
                                                        {rule.reply_to && (
                                                            <span className="text-ink-muted">
                                                                Reply-To{' '}
                                                                <span className="font-mono text-[12px] text-ink">
                                                                    {rule.reply_to}
                                                                </span>
                                                            </span>
                                                        )}
                                                        {rule.body_mode === 'template' && rule.template && (
                                                            <span className="text-ink-muted">
                                                                Template{' '}
                                                                <span className="font-mono text-[12px] text-ink">
                                                                    {rule.template}
                                                                </span>
                                                            </span>
                                                        )}
                                                    </dd>
                                                    <dt className="text-ink-muted">Subject</dt>
                                                    <dd className="truncate text-ink">
                                                        {rule.subject}
                                                    </dd>
                                                    <dt className="text-ink-muted">
                                                        {condLabel ? 'Sent when' : 'Sent'}
                                                    </dt>
                                                    <dd>
                                                        {condLabel ? (
                                                            <span className="rounded bg-subtle px-2 py-0.5 font-mono text-[11.5px] text-ink">
                                                                {condLabel}
                                                            </span>
                                                        ) : (
                                                            <span className="text-ink-secondary">
                                                                On every submission
                                                            </span>
                                                        )}
                                                    </dd>
                                                </dl>
                                            </div>
                                        </div>

                                        {workspace.canManage && (
                                            <div className="flex shrink-0 items-center gap-1.5">
                                                <Button
                                                    type="button"
                                                    variant="outline"
                                                    size="sm"
                                                    className="h-7 px-2.5 text-xs"
                                                    disabled={isTesting}
                                                    onClick={() => void runTestRule('email', rule.id)}
                                                >
                                                    {isTesting && (
                                                        <Loader2 className="mr-1 h-3 w-3 animate-spin" />
                                                    )}
                                                    Test
                                                </Button>
                                                <Button
                                                    type="button"
                                                    variant="outline"
                                                    size="sm"
                                                    className="h-7 px-2.5 text-xs"
                                                    onClick={() =>
                                                        setEditingEmail({ rule, isNew: false })
                                                    }
                                                >
                                                    Edit
                                                </Button>
                                                <DropdownMenu>
                                                    <DropdownMenuTrigger asChild>
                                                        <button
                                                            type="button"
                                                            aria-label={`More actions for ${rule.name}`}
                                                            className="grid h-7 w-7 place-items-center rounded text-ink-muted hover:bg-interactive-hover hover:text-ink"
                                                        >
                                                            <MoreHorizontal className="h-4 w-4" />
                                                        </button>
                                                    </DropdownMenuTrigger>
                                                    <DropdownMenuContent align="end">
                                                        <DropdownMenuItem
                                                            className="text-danger focus:text-danger"
                                                            onSelect={() => {
                                                                const next = {
                                                                    ...connect,
                                                                    emails: connect.emails.filter(
                                                                        (r) => r.id !== rule.id,
                                                                    ),
                                                                };
                                                                setConnect(next);
                                                                setDirty(true);
                                                            }}
                                                        >
                                                            <Trash2 className="mr-2 h-3.5 w-3.5" />
                                                            Delete rule
                                                        </DropdownMenuItem>
                                                    </DropdownMenuContent>
                                                </DropdownMenu>
                                            </div>
                                        )}
                                    </div>
                                );
                            })}
                        </div>
                    )}
                </section>

                {/* 2. Slack (`F6`) */}
                <section className="overflow-hidden rounded-xl border border-border bg-surface">
                    <div className="flex items-center justify-between gap-3 border-b border-border px-5 py-3.5">
                        <div className="flex items-center gap-2.5">
                            <Hash className="h-4 w-4 text-ink-muted" strokeWidth={1.75} aria-hidden="true" />
                            <h2 className="text-[14px] font-semibold text-ink">Slack</h2>
                        </div>
                        {workspace.canManage && (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                className="h-8 gap-1.5"
                                onClick={() =>
                                    setEditingSlack({
                                        isNew: true,
                                        rule: {
                                            id: makeRuleId('slack'),
                                            name: '#editorial-inbox',
                                            enabled: true,
                                            webhook_env: 'STOKE_SLACK_WEBHOOK',
                                            channel: null,
                                            message: null,
                                            include_fields: true,
                                            send_when: null,
                                        },
                                    })
                                }
                            >
                                <Plus className="h-3.5 w-3.5" aria-hidden="true" />
                                <span>Add Slack rule</span>
                            </Button>
                        )}
                    </div>

                    {connect.slack.length === 0 ? (
                        <div className="px-5 py-6 text-center text-[13px] text-ink-muted">
                            No Slack notifications configured.
                        </div>
                    ) : (
                        <div className="divide-y divide-border">
                            {connect.slack.map((rule) => {
                                const condLabel = summarizeCondition(rule.send_when);
                                const envName = rule.webhook_env || 'SLACK_BOT_TOKEN';
                                const configured = Boolean(envStatus[envName]);
                                const isTesting = testingKey === `slack:${rule.id}`;
                                return (
                                    <div
                                        key={rule.id}
                                        className="flex items-start justify-between gap-4 px-5 py-4"
                                    >
                                        <div className="flex min-w-0 items-start gap-3.5">
                                            <Switch
                                                disabled={!workspace.canManage}
                                                checked={rule.enabled}
                                                onCheckedChange={(checked) => {
                                                    setConnect({
                                                        ...connect,
                                                        slack: connect.slack.map((r) =>
                                                            r.id === rule.id
                                                                ? { ...r, enabled: checked }
                                                                : r,
                                                        ),
                                                    });
                                                    setDirty(true);
                                                }}
                                                className="mt-0.5 data-[state=checked]:bg-signal"
                                                aria-label={`Toggle ${rule.name}`}
                                            />
                                            <div className="min-w-0 space-y-1.5">
                                                <div className="text-[13.5px] font-semibold text-ink">
                                                    {rule.name}
                                                </div>
                                                <dl className="grid grid-cols-[72px_1fr] gap-y-1 text-[12.5px]">
                                                    <dt className="text-ink-muted">
                                                        {rule.webhook_env ? 'Webhook' : 'Channel'}
                                                    </dt>
                                                    <dd className="flex flex-wrap items-center gap-2">
                                                        <span className="font-mono text-[12px] text-ink">
                                                            {rule.webhook_env ?? rule.channel ?? '—'}
                                                        </span>
                                                        <span className="text-ink-muted">
                                                            {rule.webhook_env
                                                                ? 'environment variable'
                                                                : 'via SLACK_BOT_TOKEN'}
                                                        </span>
                                                        {!configured && (
                                                            <span className="rounded bg-amber-500/10 px-1.5 py-0.5 text-[11px] font-medium text-amber-700 dark:text-amber-300">
                                                                Not set in .env
                                                            </span>
                                                        )}
                                                    </dd>
                                                    {condLabel && (
                                                        <>
                                                            <dt className="text-ink-muted">
                                                                Sent when
                                                            </dt>
                                                            <dd>
                                                                <span className="rounded bg-subtle px-2 py-0.5 font-mono text-[11.5px] text-ink">
                                                                    {condLabel}
                                                                </span>
                                                            </dd>
                                                        </>
                                                    )}
                                                </dl>
                                            </div>
                                        </div>

                                        {workspace.canManage && (
                                            <div className="flex shrink-0 items-center gap-1.5">
                                                <Button
                                                    type="button"
                                                    variant="outline"
                                                    size="sm"
                                                    className="h-7 px-2.5 text-xs"
                                                    disabled={isTesting}
                                                    onClick={() => void runTestRule('slack', rule.id)}
                                                >
                                                    {isTesting && (
                                                        <Loader2 className="mr-1 h-3 w-3 animate-spin" />
                                                    )}
                                                    Test
                                                </Button>
                                                <Button
                                                    type="button"
                                                    variant="outline"
                                                    size="sm"
                                                    className="h-7 px-2.5 text-xs"
                                                    onClick={() =>
                                                        setEditingSlack({ rule, isNew: false })
                                                    }
                                                >
                                                    Edit
                                                </Button>
                                                <button
                                                    type="button"
                                                    aria-label={`Delete ${rule.name}`}
                                                    onClick={() => {
                                                        setConnect({
                                                            ...connect,
                                                            slack: connect.slack.filter(
                                                                (r) => r.id !== rule.id,
                                                            ),
                                                        });
                                                        setDirty(true);
                                                    }}
                                                    className="grid h-7 w-7 place-items-center rounded text-ink-muted hover:bg-danger-soft hover:text-danger"
                                                >
                                                    <Trash2 className="h-3.5 w-3.5" />
                                                </button>
                                            </div>
                                        )}
                                    </div>
                                );
                            })}
                        </div>
                    )}
                </section>

                {/* 3. Webhooks (`F6`) */}
                <section className="overflow-hidden rounded-xl border border-border bg-surface">
                    <div className="flex items-center justify-between gap-3 border-b border-border px-5 py-3.5">
                        <div className="flex items-center gap-2.5">
                            <Webhook
                                className="h-4 w-4 text-ink-muted"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <h2 className="text-[14px] font-semibold text-ink">Webhooks</h2>
                        </div>
                        {workspace.canManage && (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                className="h-8 gap-1.5"
                                onClick={() =>
                                    setEditingWebhook({
                                        isNew: true,
                                        rule: {
                                            id: makeRuleId('hook'),
                                            name: 'CRM Webhook',
                                            enabled: true,
                                            url: '',
                                            secret_env: 'STOKE_FORM_WEBHOOK_SECRET',
                                            timeout_ms: 10000,
                                            send_when: null,
                                        },
                                    })
                                }
                            >
                                <Plus className="h-3.5 w-3.5" aria-hidden="true" />
                                <span>Add webhook</span>
                            </Button>
                        )}
                    </div>

                    {connect.webhooks.length === 0 ? (
                        <div className="px-5 py-6 text-center text-[13px] text-ink-muted">
                            No form webhooks configured.
                        </div>
                    ) : (
                        <div className="divide-y divide-border">
                            {connect.webhooks.map((rule) => {
                                const lastDel = lastDeliveryByRule[`webhook:${rule.id}`];
                                const isTesting = testingKey === `webhook:${rule.id}`;
                                return (
                                    <div
                                        key={rule.id}
                                        className="flex items-start justify-between gap-4 px-5 py-4"
                                    >
                                        <div className="flex min-w-0 items-start gap-3.5">
                                            <Switch
                                                disabled={!workspace.canManage}
                                                checked={rule.enabled}
                                                onCheckedChange={(checked) => {
                                                    setConnect({
                                                        ...connect,
                                                        webhooks: connect.webhooks.map((r) =>
                                                            r.id === rule.id
                                                                ? { ...r, enabled: checked }
                                                                : r,
                                                        ),
                                                    });
                                                    setDirty(true);
                                                }}
                                                className="mt-0.5 data-[state=checked]:bg-signal"
                                                aria-label={`Toggle ${rule.name}`}
                                            />
                                            <div className="min-w-0 space-y-1.5">
                                                <div className="truncate font-mono text-[13px] font-semibold text-ink">
                                                    {rule.url || rule.name}
                                                </div>
                                                <dl className="grid grid-cols-[88px_1fr] gap-y-1 text-[12.5px]">
                                                    <dt className="text-ink-muted">Event</dt>
                                                    <dd className="flex flex-wrap items-center gap-x-3">
                                                        <span className="font-mono text-[12px] text-ink">
                                                            form.submitted
                                                        </span>
                                                        {rule.secret_env && (
                                                            <span className="text-ink-muted">
                                                                Signed{' '}
                                                                <span className="font-mono text-[12px] text-ink">
                                                                    HMAC-SHA256
                                                                </span>
                                                            </span>
                                                        )}
                                                    </dd>
                                                    {lastDel && (
                                                        <>
                                                            <dt className="text-ink-muted">
                                                                Last delivery
                                                            </dt>
                                                            <dd>
                                                                {lastDel.status === 'delivered' ? (
                                                                    <span className="inline-flex items-center gap-1 font-mono text-[12px] text-published">
                                                                        <CheckCircle2 className="h-3.5 w-3.5" />
                                                                        {lastDel.httpStatus ?? 200}{' '}
                                                                        OK · {lastDel.relativeTime}
                                                                    </span>
                                                                ) : (
                                                                    <span className="inline-flex items-center gap-1 font-mono text-[12px] text-danger">
                                                                        <AlertCircle className="h-3.5 w-3.5" />
                                                                        Failed
                                                                        {lastDel.httpStatus
                                                                            ? ` (${lastDel.httpStatus})`
                                                                            : ''}{' '}
                                                                        · {lastDel.relativeTime}
                                                                    </span>
                                                                )}
                                                            </dd>
                                                        </>
                                                    )}
                                                </dl>
                                            </div>
                                        </div>

                                        {workspace.canManage && (
                                            <div className="flex shrink-0 items-center gap-1.5">
                                                <Button
                                                    type="button"
                                                    variant="outline"
                                                    size="sm"
                                                    className="h-7 px-2.5 text-xs"
                                                    disabled={isTesting}
                                                    onClick={() =>
                                                        void runTestRule('webhook', rule.id)
                                                    }
                                                >
                                                    {isTesting && (
                                                        <Loader2 className="mr-1 h-3 w-3 animate-spin" />
                                                    )}
                                                    Test
                                                </Button>
                                                <Button
                                                    type="button"
                                                    variant="outline"
                                                    size="sm"
                                                    className="h-7 px-2.5 text-xs"
                                                    onClick={() =>
                                                        setEditingWebhook({ rule, isNew: false })
                                                    }
                                                >
                                                    Edit
                                                </Button>
                                                <button
                                                    type="button"
                                                    aria-label={`Delete ${rule.name}`}
                                                    onClick={() => {
                                                        setConnect({
                                                            ...connect,
                                                            webhooks: connect.webhooks.filter(
                                                                (r) => r.id !== rule.id,
                                                            ),
                                                        });
                                                        setDirty(true);
                                                    }}
                                                    className="grid h-7 w-7 place-items-center rounded text-ink-muted hover:bg-danger-soft hover:text-danger"
                                                >
                                                    <Trash2 className="h-3.5 w-3.5" />
                                                </button>
                                            </div>
                                        )}
                                    </div>
                                );
                            })}
                        </div>
                    )}
                </section>
            </div>

            <EmailRuleSlideout
                open={Boolean(editingEmail)}
                rule={editingEmail?.rule ?? null}
                isNew={Boolean(editingEmail?.isNew)}
                fieldVariables={fieldVariables}
                onClose={() => setEditingEmail(null)}
                onSave={handleSaveEmailRule}
                onTest={async (r) => runTestRule('email', r.id)}
                readOnly={!workspace.canManage}
            />

            <SlackRuleSlideout
                open={Boolean(editingSlack)}
                rule={editingSlack?.rule ?? null}
                isNew={Boolean(editingSlack?.isNew)}
                fieldVariables={fieldVariables}
                onClose={() => setEditingSlack(null)}
                onSave={handleSaveSlackRule}
                onTest={async (r) => runTestRule('slack', r.id)}
                readOnly={!workspace.canManage}
            />

            <WebhookRuleSlideout
                open={Boolean(editingWebhook)}
                rule={editingWebhook?.rule ?? null}
                isNew={Boolean(editingWebhook?.isNew)}
                onClose={() => setEditingWebhook(null)}
                onSave={handleSaveWebhookRule}
                onTest={async (r) => runTestRule('webhook', r.id)}
                readOnly={!workspace.canManage}
            />
        </StudioLayout>
    );
}
