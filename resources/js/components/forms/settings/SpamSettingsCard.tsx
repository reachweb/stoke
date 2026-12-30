import * as React from 'react';
import { AlertTriangle, CheckCircle2, X } from 'lucide-react';
import { SettingRow } from '@/components/forms/settings/AutomagicSettingsCard';
import { Input } from '@/components/ui/input';
import { Switch } from '@/components/ui/switch';
import { cn } from '@/lib/utils';
import type { CaptchaProvider, FormSettingsDto } from '@/types/forms';

export interface SpamSettingsCardProps {
    settings: FormSettingsDto;
    captchaEnvStatus: Record<string, boolean>;
    readOnly: boolean;
    onPatchSettings: (patch: Partial<FormSettingsDto>) => void;
}

export function SpamSettingsCard({
    settings,
    captchaEnvStatus,
    readOnly,
    onPatchSettings,
}: SpamSettingsCardProps) {
    const [blocklistInput, setBlocklistInput] = React.useState('');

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
                onPatchSettings({
                    spam: {
                        ...settings.spam,
                        blocked_emails: [...settings.spam.blocked_emails, cleaned],
                    },
                });
            }
        } else if (!settings.spam.blocked_keywords.includes(cleaned)) {
            onPatchSettings({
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
            onPatchSettings({
                spam: {
                    ...settings.spam,
                    blocked_emails: settings.spam.blocked_emails.filter((v) => v !== value),
                },
            });
        } else {
            onPatchSettings({
                spam: {
                    ...settings.spam,
                    blocked_keywords: settings.spam.blocked_keywords.filter((v) => v !== value),
                },
            });
        }
    };

    const requiredCaptchaEnvs: string[] = React.useMemo(() => {
        switch (settings.spam.captcha.provider) {
            case 'turnstile':
                return [
                    settings.spam.captcha.site_key_env || 'TURNSTILE_SITE_KEY',
                    settings.spam.captcha.secret_key_env || 'TURNSTILE_SECRET_KEY',
                ];
            case 'hcaptcha':
                return [
                    settings.spam.captcha.site_key_env || 'HCAPTCHA_SITE_KEY',
                    settings.spam.captcha.secret_key_env || 'HCAPTCHA_SECRET_KEY',
                ];
            case 'altcha':
                return [settings.spam.captcha.secret_key_env || 'ALTCHA_HMAC_KEY'];
            default:
                return [];
        }
    }, [settings.spam.captcha]);

    const missingCaptchaEnvs = requiredCaptchaEnvs.filter((name) => !captchaEnvStatus[name]);
    const allCaptchaConfigured = requiredCaptchaEnvs.length > 0 && missingCaptchaEnvs.length === 0;

    return (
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
                                onPatchSettings({
                                    spam: { ...settings.spam, honeypot_enabled: checked },
                                })
                            }
                            className="data-[state=checked]:bg-signal"
                        />
                    </div>
                    {settings.spam.honeypot_enabled && (
                        <div className="space-y-3 pl-4">
                            <div className="grid grid-cols-1 items-center gap-2 sm:grid-cols-[204px_1fr]">
                                <span className="text-[12.5px] text-ink-secondary">Field name</span>
                                <Input
                                    disabled={readOnly}
                                    value={settings.spam.honeypot_field}
                                    onChange={(e) =>
                                        onPatchSettings({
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
                                        onPatchSettings({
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
                                onPatchSettings({
                                    spam: {
                                        ...settings.spam,
                                        min_fill_seconds: Math.max(0, Number(e.target.value) || 0),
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
                                onPatchSettings({
                                    spam: {
                                        ...settings.spam,
                                        rate_limit_max: Math.max(0, Number(e.target.value) || 0),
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
                                onPatchSettings({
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
                                onPatchSettings({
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
                        {requiredCaptchaEnvs.length > 0 && (
                            <div
                                className={cn(
                                    'inline-flex items-center gap-1 font-mono text-[11.5px]',
                                    allCaptchaConfigured ? 'text-published' : 'text-draft',
                                )}
                            >
                                {allCaptchaConfigured ? (
                                    <CheckCircle2 className="h-3.5 w-3.5" />
                                ) : (
                                    <AlertTriangle className="h-3.5 w-3.5" />
                                )}
                                <span>
                                    {allCaptchaConfigured
                                        ? `${requiredCaptchaEnvs.join(' & ')} configured`
                                        : `${missingCaptchaEnvs.join(', ')} not set in .env`}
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
    );
}
