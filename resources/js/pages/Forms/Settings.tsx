import * as React from 'react';
import { Head, router, usePage } from '@inertiajs/react';
import {
    AlertTriangle,
    CheckCircle2,
    Copy,
    ExternalLink,
    Trash2,
    X,
} from 'lucide-react';
import { toast } from 'sonner';
import { FormWorkspaceHeader } from '@/components/forms/FormWorkspaceHeader';
import {
    AlertDialog,
    AlertDialogAction,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Switch } from '@/components/ui/switch';
import { Textarea } from '@/components/ui/textarea';
import { useSaveScope } from '@/hooks/useHotkeys';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch, sanitizeRelativeCpPrefix } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type {
    CaptchaProvider,
    FormCapMode,
    FormSettingsDto,
    FormWorkspaceHeaderDto,
    IpStorageMode,
} from '@/types/forms';
import type { SharedPageProps } from '@/types/inertia';

export interface FormSettingsProps {
    workspace: FormWorkspaceHeaderDto;
    settings: FormSettingsDto;
    captchaEnvStatus: Record<string, boolean>;
    publicBaseUrl: string;
    embedSnippet: string;
    etag: string | null;
    canDelete: boolean;
}

function SettingRow({
    label,
    help,
    children,
}: {
    label: string;
    help?: string;
    children: React.ReactNode;
}) {
    return (
        <div className="grid grid-cols-1 items-start gap-3 px-5 py-3.5 sm:grid-cols-[220px_1fr]">
            <div className="pt-0.5">
                <div className="text-[13px] font-medium text-ink">{label}</div>
                {help && <div className="mt-0.5 text-[12px] text-ink-muted">{help}</div>}
            </div>
            <div className="min-w-0">{children}</div>
        </div>
    );
}

/**
 * Form Settings & Automagic URL tab (`T11.7`), implementing Paraframe `F8` (`frame:wn20q2mqnv`):
 * 5 white bordered cards in an 820px centered column:
 * 1. Automagic standalone URL + Copy/Open + embed snippet
 * 2. Access, scope & limits
 * 3. Storage & privacy
 * 4. Spam protection (honeypot, fill-time, rate-limit, CAPTCHA + .env status, blocklist tags)
 * 5. Danger zone (Delete form confirmation)
 */
export default function FormSettings({
    workspace: initialWorkspace,
    settings: initialSettings,
    captchaEnvStatus: initialCaptchaEnvStatus,
    publicBaseUrl,
    embedSnippet,
    etag: initialEtag,
    canDelete,
}: FormSettingsProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = sanitizeRelativeCpPrefix(page.props.brand?.cpPrefix ?? '/cp');

    const [workspace, setWorkspace] = React.useState<FormWorkspaceHeaderDto>(initialWorkspace);
    const [settings, setSettings] = React.useState<FormSettingsDto>(() => ({
        ...initialSettings,
        spam: {
            ...initialSettings.spam,
            blocked_keywords: Array.isArray(initialSettings.spam?.blocked_keywords)
                ? initialSettings.spam.blocked_keywords
                : [],
            blocked_emails: Array.isArray(initialSettings.spam?.blocked_emails)
                ? initialSettings.spam.blocked_emails
                : [],
            blocked_ips: Array.isArray(initialSettings.spam?.blocked_ips)
                ? initialSettings.spam.blocked_ips
                : [],
        },
    }));
    const [captchaEnvStatus, setCaptchaEnvStatus] = React.useState<Record<string, boolean>>(
        initialCaptchaEnvStatus ?? {},
    );
    const [etag, setEtag] = React.useState<string | null>(initialEtag);
    const [dirty, setDirty] = React.useState(false);
    const [saving, setSaving] = React.useState(false);
    const [afterMode, setAfterMode] = React.useState<'message' | 'redirect'>(
        initialSettings.automagic.redirect_url ? 'redirect' : 'message',
    );
    const [blocklistInput, setBlocklistInput] = React.useState('');
    const [deleteOpen, setDeleteOpen] = React.useState(false);
    const [deleting, setDeleting] = React.useState(false);

    const readOnly = !workspace.canManage;
    const automagicUrl = `${publicBaseUrl}/f/${workspace.handle}`;

    const patchSettings = (patch: Partial<FormSettingsDto>) => {
        setSettings((prev) => ({ ...prev, ...patch }));
        setDirty(true);
    };

    const handleSave = React.useCallback(async () => {
        if (readOnly || saving) return;
        setSaving(true);
        try {
            const payloadSettings: FormSettingsDto = {
                ...settings,
                automagic: {
                    ...settings.automagic,
                    redirect_url:
                        afterMode === 'redirect'
                            ? settings.automagic.redirect_url?.trim() || null
                            : null,
                },
            };
            const resp = await cpFetch(`${cpPrefix}/forms/${workspace.handle}/settings`, {
                method: 'PUT',
                headers: buildJsonHeaders(),
                body: JSON.stringify({
                    settings: payloadSettings,
                    expectedEtag: etag,
                }),
            });
            const data = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                etag?: string;
                settings?: FormSettingsDto;
                workspace?: FormWorkspaceHeaderDto;
                captchaEnvStatus?: Record<string, boolean>;
                message?: string;
                errors?: Record<string, string[] | string>;
            };

            if (!resp.ok) {
                const firstErr = data.errors
                    ? Object.values(data.errors)
                          .flatMap((v) => (Array.isArray(v) ? v : [v]))
                          .find(Boolean)
                    : undefined;
                toast.error(firstErr ?? data.message ?? 'Could not save settings.');
                return;
            }
            if (data.etag) setEtag(data.etag);
            if (data.settings) setSettings(data.settings);
            if (data.workspace) setWorkspace(data.workspace);
            if (data.captchaEnvStatus) setCaptchaEnvStatus(data.captchaEnvStatus);
            setDirty(false);
            toast.success('Form settings saved.');
        } catch {
            toast.error('Network error while saving settings.');
        } finally {
            setSaving(false);
        }
    }, [afterMode, cpPrefix, etag, readOnly, saving, settings, workspace.handle]);

    useSaveScope({
        scopeId: `form-settings:${workspace.handle}`,
        isDirty: dirty,
        isSaving: saving,
        enabled: !readOnly,
        onSave: handleSave,
    });

    const copyText = async (text: string, label: string) => {
        try {
            await navigator.clipboard.writeText(text);
            toast.success(`Copied ${label}`);
        } catch {
            toast.error('Could not copy to clipboard.');
        }
    };

    const combinedBlockTags = React.useMemo(
        () => [
            ...settings.spam.blocked_keywords.map((v) => ({ kind: 'keyword' as const, value: v })),
            ...settings.spam.blocked_emails.map((v) => ({ kind: 'email' as const, value: v })),
        ],
        [settings.spam.blocked_emails, settings.spam.blocked_keywords],
    );

    const addBlockTag = (raw: string) => {
        const cleaned = raw.trim();
        if (!cleaned) return;
        if (cleaned.includes('@')) {
            if (!settings.spam.blocked_emails.includes(cleaned)) {
                patchSettings({
                    spam: {
                        ...settings.spam,
                        blocked_emails: [...settings.spam.blocked_emails, cleaned],
                    },
                });
            }
        } else if (!settings.spam.blocked_keywords.includes(cleaned)) {
            patchSettings({
                spam: {
                    ...settings.spam,
                    blocked_keywords: [...settings.spam.blocked_keywords, cleaned],
                },
            });
        }
        setBlocklistInput('');
    };

    const removeBlockTag = (kind: 'keyword' | 'email', value: string) => {
        if (kind === 'email') {
            patchSettings({
                spam: {
                    ...settings.spam,
                    blocked_emails: settings.spam.blocked_emails.filter((v) => v !== value),
                },
            });
        } else {
            patchSettings({
                spam: {
                    ...settings.spam,
                    blocked_keywords: settings.spam.blocked_keywords.filter((v) => v !== value),
                },
            });
        }
    };

    const handleDeleteForm = async () => {
        setDeleting(true);
        try {
            const resp = await cpFetch(`${cpPrefix}/forms/${workspace.handle}`, {
                method: 'DELETE',
                headers: buildJsonHeaders(),
            });
            if (!resp.ok) {
                toast.error('Could not delete form.');
                return;
            }
            toast.success(`Deleted form "${workspace.title}".`);
            router.visit(`${cpPrefix}/forms`);
        } catch {
            toast.error('Network error while deleting form.');
        } finally {
            setDeleting(false);
        }
    };

    const primaryCaptchaEnv =
        settings.spam.captcha.provider === 'turnstile'
            ? settings.spam.captcha.secret_key_env || 'TURNSTILE_SECRET_KEY'
            : settings.spam.captcha.provider === 'hcaptcha'
              ? settings.spam.captcha.secret_key_env || 'HCAPTCHA_SECRET_KEY'
              : settings.spam.captcha.provider === 'altcha'
                ? settings.spam.captcha.secret_key_env || 'ALTCHA_HMAC_KEY'
                : null;
    const captchaConfigured = primaryCaptchaEnv ? Boolean(captchaEnvStatus[primaryCaptchaEnv]) : true;

    return (
        <StudioLayout
            activeSection="forms"
            customTopBar={(helpers) => (
                <FormWorkspaceHeader
                    workspace={workspace}
                    activeTab="settings"
                    helpers={helpers}
                    onSave={() => void handleSave()}
                    saving={saving}
                    dirty={dirty}
                />
            )}
        >
            <Head title={`${workspace.title} · Settings`} />

            <div className="mx-auto w-full max-w-[820px] space-y-5 px-4 pt-6 pb-10 sm:px-6">
                {/* 1. Automagic standalone URL (`F8`) */}
                <section className="overflow-hidden rounded-xl border border-border bg-surface">
                    <div className="flex items-center justify-between border-b border-border px-5 py-3.5">
                        <h2 className="text-[14px] font-semibold text-ink">
                            Automagic standalone URL
                        </h2>
                        <Switch
                            disabled={readOnly}
                            checked={settings.automagic.enabled}
                            onCheckedChange={(checked) =>
                                patchSettings({
                                    automagic: { ...settings.automagic, enabled: checked },
                                })
                            }
                            className="data-[state=checked]:bg-signal"
                            aria-label="Enable Automagic standalone URL"
                        />
                    </div>

                    <div className="divide-y divide-border">
                        <SettingRow label="Address">
                            <div className="flex flex-wrap items-center gap-2">
                                <Input
                                    readOnly
                                    value={automagicUrl}
                                    className="h-9 flex-1 bg-subtle font-mono text-[12.5px] text-ink"
                                />
                                <Button
                                    type="button"
                                    variant="outline"
                                    size="sm"
                                    className="h-9 gap-1.5"
                                    onClick={() => void copyText(automagicUrl, 'Automagic URL')}
                                >
                                    <Copy className="h-3.5 w-3.5" />
                                    Copy
                                </Button>
                                <Button
                                    type="button"
                                    variant="outline"
                                    size="sm"
                                    className="h-9 gap-1.5"
                                    asChild
                                >
                                    <a
                                        href={`/f/${workspace.handle}`}
                                        target="_blank"
                                        rel="noopener noreferrer"
                                    >
                                        <ExternalLink className="h-3.5 w-3.5" />
                                        Open
                                    </a>
                                </Button>
                            </div>
                        </SettingRow>

                        <SettingRow label="Page title">
                            <Input
                                disabled={readOnly}
                                value={settings.automagic.title ?? ''}
                                onChange={(e) =>
                                    patchSettings({
                                        automagic: {
                                            ...settings.automagic,
                                            title: e.target.value || null,
                                        },
                                    })
                                }
                                placeholder={settings.title}
                            />
                        </SettingRow>

                        <SettingRow label="Intro text" help="Shown above the form">
                            <Textarea
                                disabled={readOnly}
                                rows={2}
                                value={settings.automagic.intro ?? ''}
                                onChange={(e) =>
                                    patchSettings({
                                        automagic: {
                                            ...settings.automagic,
                                            intro: e.target.value || null,
                                        },
                                    })
                                }
                                placeholder="Short introduction shown above the fields…"
                            />
                        </SettingRow>

                        <SettingRow label="After submitting" help="What the sender sees next">
                            <div className="space-y-2">
                                <div className="inline-flex rounded-md border border-border bg-subtle p-0.5">
                                    {(
                                        [
                                            { key: 'message', label: 'Thank-you message' },
                                            { key: 'redirect', label: 'Redirect URL' },
                                        ] as const
                                    ).map((m) => (
                                        <button
                                            key={m.key}
                                            type="button"
                                            disabled={readOnly}
                                            onClick={() => {
                                                setAfterMode(m.key);
                                                setDirty(true);
                                            }}
                                            className={cn(
                                                'rounded px-2.5 py-1 text-xs font-medium',
                                                afterMode === m.key
                                                    ? 'bg-surface text-ink shadow-xs'
                                                    : 'text-ink-muted hover:text-ink',
                                            )}
                                        >
                                            {m.label}
                                        </button>
                                    ))}
                                </div>
                                {afterMode === 'message' ? (
                                    <Input
                                        disabled={readOnly}
                                        value={settings.automagic.thank_you_message ?? ''}
                                        onChange={(e) =>
                                            patchSettings({
                                                automagic: {
                                                    ...settings.automagic,
                                                    thank_you_message: e.target.value || null,
                                                },
                                            })
                                        }
                                        placeholder="Thanks for writing. We'll reply soon."
                                    />
                                ) : (
                                    <Input
                                        disabled={readOnly}
                                        value={settings.automagic.redirect_url ?? ''}
                                        onChange={(e) =>
                                            patchSettings({
                                                automagic: {
                                                    ...settings.automagic,
                                                    redirect_url: e.target.value || null,
                                                },
                                            })
                                        }
                                        placeholder="/thank-you"
                                        className="font-mono text-[12.5px]"
                                    />
                                )}
                            </div>
                        </SettingRow>

                        <SettingRow
                            label="Hide from search engines"
                            help="Adds noindex to the page"
                        >
                            <div className="flex justify-end">
                                <Switch
                                    disabled={readOnly}
                                    checked={settings.automagic.noindex}
                                    onCheckedChange={(checked) =>
                                        patchSettings({
                                            automagic: { ...settings.automagic, noindex: checked },
                                        })
                                    }
                                    className="data-[state=checked]:bg-signal"
                                />
                            </div>
                        </SettingRow>

                        <SettingRow label="Embed in a template">
                            <div className="flex items-center justify-between gap-2 rounded-md border border-border bg-subtle px-3 py-2">
                                <code className="font-mono text-[12.5px] text-ink">
                                    {embedSnippet}
                                </code>
                                <Button
                                    type="button"
                                    variant="ghost"
                                    size="sm"
                                    className="h-7 gap-1 px-2 text-xs"
                                    onClick={() => void copyText(embedSnippet, 'template snippet')}
                                >
                                    <Copy className="h-3.5 w-3.5" />
                                    Copy
                                </Button>
                            </div>
                        </SettingRow>
                    </div>
                </section>

                {/* 2. Access, scope & limits (`F8`) */}
                <section className="overflow-hidden rounded-xl border border-border bg-surface">
                    <div className="border-b border-border px-5 py-3.5">
                        <h2 className="text-[14px] font-semibold text-ink">
                            Access, scope &amp; limits
                        </h2>
                    </div>

                    <div className="divide-y divide-border">
                        <SettingRow
                            label="Entry-scoped form"
                            help="Attach across multiple entries with isolated submission limits"
                        >
                            <div className="flex justify-end">
                                <Switch
                                    disabled={readOnly}
                                    checked={settings.entryScoped}
                                    onCheckedChange={(checked) =>
                                        patchSettings({ entryScoped: checked })
                                    }
                                    className="data-[state=checked]:bg-signal"
                                />
                            </div>
                        </SettingRow>

                        <SettingRow
                            label="Require sign-in"
                            help="Only signed-in people can submit"
                        >
                            <div className="flex justify-end">
                                <Switch
                                    disabled={readOnly}
                                    checked={settings.requireLogin}
                                    onCheckedChange={(checked) =>
                                        patchSettings({ requireLogin: checked })
                                    }
                                    className="data-[state=checked]:bg-signal"
                                />
                            </div>
                        </SettingRow>

                        <SettingRow label="Submission cap">
                            <div className="flex flex-wrap items-center justify-end gap-2">
                                <div className="inline-flex rounded-md border border-border bg-subtle p-0.5">
                                    {(
                                        [
                                            { key: 'unlimited', label: 'Unlimited' },
                                            { key: 'total', label: 'Total' },
                                            { key: 'daily', label: 'Daily' },
                                            { key: 'weekly', label: 'Weekly' },
                                            { key: 'monthly', label: 'Monthly' },
                                        ] as ReadonlyArray<{ key: FormCapMode; label: string }>
                                    ).map((m) => (
                                        <button
                                            key={m.key}
                                            type="button"
                                            disabled={readOnly}
                                            onClick={() =>
                                                patchSettings({
                                                    limits: {
                                                        ...settings.limits,
                                                        cap_mode: m.key,
                                                        cap_count:
                                                            m.key === 'unlimited'
                                                                ? null
                                                                : settings.limits.cap_count ?? 100,
                                                    },
                                                })
                                            }
                                            className={cn(
                                                'rounded px-2.5 py-1 text-xs font-medium',
                                                settings.limits.cap_mode === m.key
                                                    ? 'bg-surface text-ink shadow-xs'
                                                    : 'text-ink-muted hover:text-ink',
                                            )}
                                        >
                                            {m.label}
                                        </button>
                                    ))}
                                </div>
                                {settings.limits.cap_mode !== 'unlimited' && (
                                    <Input
                                        type="number"
                                        min={1}
                                        disabled={readOnly}
                                        value={settings.limits.cap_count ?? 100}
                                        onChange={(e) =>
                                            patchSettings({
                                                limits: {
                                                    ...settings.limits,
                                                    cap_count: Math.max(
                                                        1,
                                                        Number(e.target.value) || 1,
                                                    ),
                                                },
                                            })
                                        }
                                        className="h-8 w-24 font-mono text-xs"
                                    />
                                )}
                            </div>
                        </SettingRow>

                        <SettingRow label="Opens" help="Date and time">
                            <div className="flex justify-end">
                                <Input
                                    type="datetime-local"
                                    disabled={readOnly}
                                    value={
                                        settings.limits.opens_at
                                            ? settings.limits.opens_at.slice(0, 16)
                                            : ''
                                    }
                                    onChange={(e) =>
                                        patchSettings({
                                            limits: {
                                                ...settings.limits,
                                                opens_at: e.target.value
                                                    ? new Date(e.target.value).toISOString()
                                                    : null,
                                            },
                                        })
                                    }
                                    className="w-56 font-mono text-xs"
                                />
                            </div>
                        </SettingRow>

                        <SettingRow label="Closes" help="Date and time">
                            <div className="flex justify-end">
                                <Input
                                    type="datetime-local"
                                    disabled={readOnly}
                                    value={
                                        settings.limits.closes_at
                                            ? settings.limits.closes_at.slice(0, 16)
                                            : ''
                                    }
                                    onChange={(e) =>
                                        patchSettings({
                                            limits: {
                                                ...settings.limits,
                                                closes_at: e.target.value
                                                    ? new Date(e.target.value).toISOString()
                                                    : null,
                                            },
                                        })
                                    }
                                    className="w-56 font-mono text-xs"
                                />
                            </div>
                        </SettingRow>
                    </div>
                </section>

                {/* 3. Storage & privacy (`F8`) */}
                <section className="overflow-hidden rounded-xl border border-border bg-surface">
                    <div className="border-b border-border px-5 py-3.5">
                        <h2 className="text-[14px] font-semibold text-ink">
                            Storage &amp; privacy
                        </h2>
                    </div>

                    <div className="divide-y divide-border">
                        <SettingRow
                            label="Store submissions"
                            help="Keep a copy in the Submissions tab"
                        >
                            <div className="flex justify-end">
                                <Switch
                                    disabled={readOnly}
                                    checked={settings.store}
                                    onCheckedChange={(checked) =>
                                        patchSettings({ store: checked })
                                    }
                                    className="data-[state=checked]:bg-signal"
                                />
                            </div>
                        </SettingRow>

                        <SettingRow label="Auto-delete after">
                            <div className="flex justify-end">
                                <select
                                    disabled={readOnly}
                                    value={settings.privacy.retention_days ?? ''}
                                    onChange={(e) =>
                                        patchSettings({
                                            privacy: {
                                                ...settings.privacy,
                                                retention_days: e.target.value
                                                    ? Number(e.target.value)
                                                    : null,
                                            },
                                        })
                                    }
                                    className="h-9 w-48 rounded-md border border-border bg-surface px-2.5 text-[13px] text-ink"
                                >
                                    <option value="">Never</option>
                                    <option value="30">30 days</option>
                                    <option value="90">90 days</option>
                                    <option value="180">180 days</option>
                                    <option value="365">365 days</option>
                                </select>
                            </div>
                        </SettingRow>

                        <SettingRow label="IP address storage">
                            <div className="flex justify-end">
                                <div className="inline-flex rounded-md border border-border bg-subtle p-0.5">
                                    {(
                                        [
                                            { key: 'none', label: 'None' },
                                            { key: 'hashed', label: 'Hashed' },
                                            { key: 'full', label: 'Full' },
                                        ] as ReadonlyArray<{ key: IpStorageMode; label: string }>
                                    ).map((m) => (
                                        <button
                                            key={m.key}
                                            type="button"
                                            disabled={readOnly}
                                            onClick={() =>
                                                patchSettings({
                                                    privacy: {
                                                        ...settings.privacy,
                                                        ip_storage: m.key,
                                                    },
                                                })
                                            }
                                            className={cn(
                                                'rounded px-3 py-1 text-xs font-medium',
                                                settings.privacy.ip_storage === m.key
                                                    ? 'bg-surface text-ink shadow-xs'
                                                    : 'text-ink-muted hover:text-ink',
                                            )}
                                        >
                                            {m.label}
                                        </button>
                                    ))}
                                </div>
                            </div>
                        </SettingRow>
                    </div>
                </section>

                {/* 4. Spam protection (`F8`) */}
                <section className="overflow-hidden rounded-xl border border-border bg-surface">
                    <div className="border-b border-border px-5 py-3.5">
                        <h2 className="text-[14px] font-semibold text-ink">Spam protection</h2>
                    </div>

                    <div className="divide-y divide-border">
                        <div className="space-y-3 px-5 py-3.5">
                            <div className="flex items-center justify-between gap-4">
                                <div>
                                    <div className="text-[13px] font-medium text-ink">Honeypot</div>
                                    <div className="text-[12px] text-ink-muted">
                                        A hidden field that only bots fill in
                                    </div>
                                </div>
                                <Switch
                                    disabled={readOnly}
                                    checked={settings.spam.honeypot_enabled}
                                    onCheckedChange={(checked) =>
                                        patchSettings({
                                            spam: { ...settings.spam, honeypot_enabled: checked },
                                        })
                                    }
                                    className="data-[state=checked]:bg-signal"
                                />
                            </div>
                            {settings.spam.honeypot_enabled && (
                                <div className="space-y-3 pl-4">
                                    <div className="grid grid-cols-1 items-center gap-2 sm:grid-cols-[204px_1fr]">
                                        <span className="text-[12.5px] text-ink-secondary">
                                            Field name
                                        </span>
                                        <Input
                                            disabled={readOnly}
                                            value={settings.spam.honeypot_field}
                                            onChange={(e) =>
                                                patchSettings({
                                                    spam: {
                                                        ...settings.spam,
                                                        honeypot_field: e.target.value,
                                                    },
                                                })
                                            }
                                            className="h-8 font-mono text-[12.5px]"
                                        />
                                    </div>
                                    <div className="flex items-center justify-between gap-4">
                                        <div>
                                            <div className="text-[12.5px] font-medium text-ink">
                                                Silent fake-success
                                            </div>
                                            <div className="text-[11.5px] text-ink-muted">
                                                Bots see the usual confirmation
                                            </div>
                                        </div>
                                        <Switch
                                            disabled={readOnly}
                                            checked={settings.spam.honeypot_silent_success}
                                            onCheckedChange={(checked) =>
                                                patchSettings({
                                                    spam: {
                                                        ...settings.spam,
                                                        honeypot_silent_success: checked,
                                                    },
                                                })
                                            }
                                            className="data-[state=checked]:bg-signal"
                                        />
                                    </div>
                                </div>
                            )}
                        </div>

                        <SettingRow
                            label="Minimum fill time"
                            help="Faster submissions count as spam"
                        >
                            <div className="flex items-center justify-end gap-2">
                                <Input
                                    type="number"
                                    aria-label="Minimum fill time seconds"
                                    min={0}
                                    max={60}
                                    disabled={readOnly}
                                    value={settings.spam.min_fill_seconds}
                                    onChange={(e) =>
                                        patchSettings({
                                            spam: {
                                                ...settings.spam,
                                                min_fill_seconds: Math.max(
                                                    0,
                                                    Number(e.target.value) || 0,
                                                ),
                                            },
                                        })
                                    }
                                    className="h-8 w-20 text-right font-mono text-xs"
                                />
                                <span className="text-xs text-ink-muted">seconds</span>
                            </div>
                        </SettingRow>

                        <SettingRow label="Per-IP rate limit">
                            <div className="flex items-center justify-end gap-2">
                                <Input
                                    type="number"
                                    min={0}
                                    max={1000}
                                    disabled={readOnly}
                                    value={settings.spam.rate_limit_max}
                                    onChange={(e) =>
                                        patchSettings({
                                            spam: {
                                                ...settings.spam,
                                                rate_limit_max: Math.max(
                                                    0,
                                                    Number(e.target.value) || 0,
                                                ),
                                            },
                                        })
                                    }
                                    className="h-8 w-16 text-right font-mono text-xs"
                                />
                                <span className="text-xs text-ink-muted">per</span>
                                <Input
                                    type="number"
                                    min={1}
                                    max={1440}
                                    disabled={readOnly}
                                    value={settings.spam.rate_limit_window_minutes}
                                    onChange={(e) =>
                                        patchSettings({
                                            spam: {
                                                ...settings.spam,
                                                rate_limit_window_minutes: Math.max(
                                                    1,
                                                    Number(e.target.value) || 1,
                                                ),
                                            },
                                        })
                                    }
                                    className="h-8 w-16 text-right font-mono text-xs"
                                />
                                <span className="text-xs text-ink-muted">min</span>
                            </div>
                        </SettingRow>

                        <SettingRow label="CAPTCHA">
                            <div className="flex flex-col items-end gap-1.5">
                                <select
                                    disabled={readOnly}
                                    value={settings.spam.captcha.provider}
                                    onChange={(e) =>
                                        patchSettings({
                                            spam: {
                                                ...settings.spam,
                                                captcha: {
                                                    ...settings.spam.captcha,
                                                    provider: e.target.value as CaptchaProvider,
                                                },
                                            },
                                        })
                                    }
                                    className="h-9 w-56 rounded-md border border-border bg-surface px-2.5 text-[13px] text-ink"
                                >
                                    <option value="none">None</option>
                                    <option value="turnstile">Cloudflare Turnstile</option>
                                    <option value="hcaptcha">hCaptcha</option>
                                    <option value="altcha">Altcha (self-hosted PoW)</option>
                                </select>
                                {primaryCaptchaEnv && (
                                    <div
                                        className={cn(
                                            'inline-flex items-center gap-1 font-mono text-[11.5px]',
                                            captchaConfigured
                                                ? 'text-published'
                                                : 'text-amber-600 dark:text-amber-400',
                                        )}
                                    >
                                        {captchaConfigured ? (
                                            <CheckCircle2 className="h-3.5 w-3.5" />
                                        ) : (
                                            <AlertTriangle className="h-3.5 w-3.5" />
                                        )}
                                        <span>
                                            {primaryCaptchaEnv}{' '}
                                            {captchaConfigured ? 'configured' : 'not set in .env'}
                                        </span>
                                    </div>
                                )}
                            </div>
                        </SettingRow>

                        <SettingRow
                            label="Blocked keywords and emails"
                            help="Use * to match any address"
                        >
                            <div className="flex flex-wrap items-center gap-1.5 rounded-md border border-border bg-surface p-1.5 dark:bg-subtle">
                                {combinedBlockTags.map((tag) => (
                                    <span
                                        key={`${tag.kind}:${tag.value}`}
                                        className="inline-flex items-center gap-1 rounded bg-subtle px-2 py-0.5 font-mono text-[11.5px] text-ink dark:bg-surface"
                                    >
                                        <span>{tag.value}</span>
                                        {!readOnly && (
                                            <button
                                                type="button"
                                                onClick={() => removeBlockTag(tag.kind, tag.value)}
                                                aria-label={`Remove ${tag.value}`}
                                                className="text-ink-muted hover:text-ink"
                                            >
                                                <X className="h-3 w-3" />
                                            </button>
                                        )}
                                    </span>
                                ))}
                                <input
                                    disabled={readOnly}
                                    value={blocklistInput}
                                    onChange={(e) => setBlocklistInput(e.target.value)}
                                    onKeyDown={(e) => {
                                        if (e.key === 'Enter' || e.key === ',') {
                                            e.preventDefault();
                                            addBlockTag(blocklistInput);
                                        }
                                    }}
                                    placeholder="Add another"
                                    className="min-w-[100px] flex-1 bg-transparent px-1 py-0.5 text-[12.5px] text-ink outline-none placeholder:text-ink-muted"
                                />
                            </div>
                        </SettingRow>
                    </div>
                </section>

                {/* 5. Danger zone (`F8`) */}
                {canDelete && (
                    <section className="overflow-hidden rounded-xl border border-danger-border/60 bg-surface">
                        <div className="border-b border-border px-5 py-3.5">
                            <h2 className="text-[14px] font-semibold text-ink">Danger zone</h2>
                        </div>
                        <div className="flex flex-wrap items-center justify-between gap-4 px-5 py-4">
                            <div>
                                <div className="text-[13px] font-medium text-ink">Delete form</div>
                                <div className="text-[12px] text-ink-muted">
                                    Removes the form and its {workspace.submissionsCount}{' '}
                                    submissions. This can&apos;t be undone.
                                </div>
                            </div>
                            <Button
                                type="button"
                                onClick={() => setDeleteOpen(true)}
                                className="h-9 gap-1.5 bg-danger text-white hover:bg-danger/90"
                            >
                                <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                                <span>Delete form</span>
                            </Button>
                        </div>
                    </section>
                )}
            </div>

            <AlertDialog open={deleteOpen} onOpenChange={setDeleteOpen}>
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>Delete “{workspace.title}”?</AlertDialogTitle>
                        <AlertDialogDescription>
                            This permanently deletes <code className="font-mono">{workspace.handle}</code>,
                            its Blueprint, and all {workspace.submissionsCount} stored submissions
                            and uploaded files.
                        </AlertDialogDescription>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel disabled={deleting}>Cancel</AlertDialogCancel>
                        <AlertDialogAction
                            disabled={deleting}
                            onClick={(e) => {
                                e.preventDefault();
                                void handleDeleteForm();
                            }}
                            className="bg-danger text-white hover:bg-danger/90"
                        >
                            {deleting ? 'Deleting…' : 'Delete form'}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </StudioLayout>
    );
}
