import * as React from 'react';
import { Copy, ExternalLink } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Switch } from '@/components/ui/switch';
import { Textarea } from '@/components/ui/textarea';
import { cn } from '@/lib/utils';
import type { FormSettingsDto } from '@/types/forms';

export function SettingRow({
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

export interface AutomagicSettingsCardProps {
    handle: string;
    settings: FormSettingsDto;
    automagicUrl: string;
    embedSnippet: string;
    afterMode: 'message' | 'redirect';
    readOnly: boolean;
    onAfterModeChange: (mode: 'message' | 'redirect') => void;
    onPatchSettings: (patch: Partial<FormSettingsDto>) => void;
    onCopyText: (text: string, label: string) => void;
}

export function AutomagicSettingsCard({
    handle,
    settings,
    automagicUrl,
    embedSnippet,
    afterMode,
    readOnly,
    onAfterModeChange,
    onPatchSettings,
    onCopyText,
}: AutomagicSettingsCardProps) {
    return (
        <section className="overflow-hidden rounded-xl border border-border bg-surface">
            <div className="flex items-center justify-between border-b border-border px-5 py-3.5">
                <h2 className="text-[14px] font-semibold text-ink">Automagic standalone URL</h2>
                <Switch
                    disabled={readOnly}
                    checked={settings.automagic.enabled}
                    onCheckedChange={(checked) =>
                        onPatchSettings({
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
                            onClick={() => onCopyText(automagicUrl, 'Automagic URL')}
                        >
                            <Copy className="h-3.5 w-3.5" />
                            Copy
                        </Button>
                        <Button type="button" variant="outline" size="sm" className="h-9 gap-1.5" asChild>
                            <a
                                href={`/f/${handle}`}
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
                            onPatchSettings({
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
                            onPatchSettings({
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
                                    onClick={() => onAfterModeChange(m.key)}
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
                                    onPatchSettings({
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
                                    onPatchSettings({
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

                <SettingRow label="Hide from search engines" help="Adds noindex to the page">
                    <div className="flex justify-end">
                        <Switch
                            disabled={readOnly}
                            checked={settings.automagic.noindex}
                            onCheckedChange={(checked) =>
                                onPatchSettings({
                                    automagic: { ...settings.automagic, noindex: checked },
                                })
                            }
                            className="data-[state=checked]:bg-signal"
                        />
                    </div>
                </SettingRow>

                <SettingRow label="Embed in a template">
                    <div className="flex items-center justify-between gap-2 rounded-md border border-border bg-subtle px-3 py-2">
                        <code className="font-mono text-[12.5px] text-ink">{embedSnippet}</code>
                        <Button
                            type="button"
                            variant="ghost"
                            size="sm"
                            className="h-7 gap-1 px-2 text-xs"
                            onClick={() => onCopyText(embedSnippet, 'template snippet')}
                        >
                            <Copy className="h-3.5 w-3.5" />
                            Copy
                        </Button>
                    </div>
                </SettingRow>
            </div>
        </section>
    );
}
