import * as React from 'react';
import { Head, usePage } from '@inertiajs/react';
import { toast } from 'sonner';
import { EmailRulesSection } from '@/components/forms/connect/EmailRulesSection';
import { SlackRulesSection } from '@/components/forms/connect/SlackRulesSection';
import { WebhookRulesSection } from '@/components/forms/connect/WebhookRulesSection';
import { EmailRuleSlideout } from '@/components/forms/EmailRuleSlideout';
import { FormWorkspaceHeader } from '@/components/forms/FormWorkspaceHeader';
import { SlackRuleSlideout } from '@/components/forms/SlackRuleSlideout';
import { UnsavedChangesDialog } from '@/components/forms/UnsavedChangesDialog';
import { WebhookRuleSlideout } from '@/components/forms/WebhookRuleSlideout';
import { useSaveScope } from '@/hooks/useHotkeys';
import { useUnsavedChangesGuard } from '@/hooks/useUnsavedChangesGuard';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch, sanitizeRelativeCpPrefix } from '@/lib/csrf';
import type {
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

function makeRuleId(prefix: string): string {
    return `${prefix}_${Math.random().toString(36).slice(2, 8)}`;
}

function normalizeConnect(raw?: Partial<FormConnectConfigDto> | null): FormConnectConfigDto {
    return {
        emails: Array.isArray(raw?.emails) ? raw.emails : [],
        slack: Array.isArray(raw?.slack) ? raw.slack : [],
        webhooks: Array.isArray(raw?.webhooks) ? raw.webhooks : [],
    };
}

/**
 * Form Connect tab (`T11.7`), implementing Paraframe `F6` (`frame:vdmhdtsajp`) and
 * `F7` (`frame:qdyu0to0bt`).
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
    const savingRef = React.useRef(false);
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
        async (nextConnect: FormConnectConfigDto): Promise<boolean> => {
            if (!workspace.canManage || savingRef.current) return false;
            savingRef.current = true;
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
                else setConnect(nextConnect);
                if (data.envStatus) setEnvStatus(data.envStatus);
                setDirty(false);
                toast.success('Connect settings saved.');
                return true;
            } catch {
                toast.error('Network error while saving Connect settings.');
                return false;
            } finally {
                savingRef.current = false;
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

    const navGuard = useUnsavedChangesGuard(dirty);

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

    const handleSaveEmailRule = async (savedRule: FormEmailRuleDto): Promise<boolean> => {
        const prev = connect;
        const next: FormConnectConfigDto = {
            ...connect,
            emails: editingEmail?.isNew
                ? [...connect.emails, savedRule]
                : connect.emails.map((r) => (r.id === savedRule.id ? savedRule : r)),
        };
        const ok = await persistConnect(next);
        if (ok) {
            setEditingEmail(null);
            return true;
        }
        setConnect(prev);
        return false;
    };

    const handleSaveSlackRule = async (savedRule: FormSlackRuleDto): Promise<boolean> => {
        const prev = connect;
        const next: FormConnectConfigDto = {
            ...connect,
            slack: editingSlack?.isNew
                ? [...connect.slack, savedRule]
                : connect.slack.map((r) => (r.id === savedRule.id ? savedRule : r)),
        };
        const ok = await persistConnect(next);
        if (ok) {
            setEditingSlack(null);
            return true;
        }
        setConnect(prev);
        return false;
    };

    const handleSaveWebhookRule = async (savedRule: FormWebhookRuleDto): Promise<boolean> => {
        const prev = connect;
        const next: FormConnectConfigDto = {
            ...connect,
            webhooks: editingWebhook?.isNew
                ? [...connect.webhooks, savedRule]
                : connect.webhooks.map((r) => (r.id === savedRule.id ? savedRule : r)),
        };
        const ok = await persistConnect(next);
        if (ok) {
            setEditingWebhook(null);
            return true;
        }
        setConnect(prev);
        return false;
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
                <EmailRulesSection
                    cpPrefix={cpPrefix}
                    canManage={workspace.canManage}
                    mailHealth={mailHealth}
                    rules={connect.emails}
                    testingKey={testingKey}
                    onAdd={() =>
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
                    onToggle={(ruleId, enabled) => {
                        setConnect((prev) => ({
                            ...prev,
                            emails: prev.emails.map((r) =>
                                r.id === ruleId ? { ...r, enabled } : r,
                            ),
                        }));
                        setDirty(true);
                    }}
                    onEdit={(rule) => setEditingEmail({ rule, isNew: false })}
                    onDelete={(ruleId) => {
                        setConnect((prev) => ({
                            ...prev,
                            emails: prev.emails.filter((r) => r.id !== ruleId),
                        }));
                        setDirty(true);
                    }}
                    onTest={(ruleId) => void runTestRule('email', ruleId)}
                />

                <SlackRulesSection
                    canManage={workspace.canManage}
                    rules={connect.slack}
                    envStatus={envStatus}
                    testingKey={testingKey}
                    onAdd={() =>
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
                    onToggle={(ruleId, enabled) => {
                        setConnect((prev) => ({
                            ...prev,
                            slack: prev.slack.map((r) => (r.id === ruleId ? { ...r, enabled } : r)),
                        }));
                        setDirty(true);
                    }}
                    onEdit={(rule) => setEditingSlack({ rule, isNew: false })}
                    onDelete={(ruleId) => {
                        setConnect((prev) => ({
                            ...prev,
                            slack: prev.slack.filter((r) => r.id !== ruleId),
                        }));
                        setDirty(true);
                    }}
                    onTest={(ruleId) => void runTestRule('slack', ruleId)}
                />

                <WebhookRulesSection
                    canManage={workspace.canManage}
                    rules={connect.webhooks}
                    envStatus={envStatus}
                    lastDeliveryByRule={lastDeliveryByRule}
                    testingKey={testingKey}
                    onAdd={() =>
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
                    onToggle={(ruleId, enabled) => {
                        setConnect((prev) => ({
                            ...prev,
                            webhooks: prev.webhooks.map((r) =>
                                r.id === ruleId ? { ...r, enabled } : r,
                            ),
                        }));
                        setDirty(true);
                    }}
                    onEdit={(rule) => setEditingWebhook({ rule, isNew: false })}
                    onDelete={(ruleId) => {
                        setConnect((prev) => ({
                            ...prev,
                            webhooks: prev.webhooks.filter((r) => r.id !== ruleId),
                        }));
                        setDirty(true);
                    }}
                    onTest={(ruleId) => void runTestRule('webhook', ruleId)}
                />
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

            <UnsavedChangesDialog
                open={Boolean(navGuard.pendingNavUrl)}
                onCancel={navGuard.cancelLeave}
                onConfirmLeave={navGuard.confirmLeave}
            />
        </StudioLayout>
    );
}
