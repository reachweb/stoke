import { SettingRow } from '@/components/forms/settings/AutomagicSettingsCard';
import { Input } from '@/components/ui/input';
import { Switch } from '@/components/ui/switch';
import { cn } from '@/lib/utils';
import type { FormCapMode, FormSettingsDto } from '@/types/forms';

/**
 * Formats an RFC 3339 UTC timestamp into the local `YYYY-MM-DDTHH:mm` value expected by
 * `<input type="datetime-local">` without shifting hours on every edit cycle.
 */
export function isoToLocalDatetimeInput(iso: string | null | undefined): string {
    if (!iso) return '';
    const date = new Date(iso);
    if (Number.isNaN(date.getTime())) return '';
    const pad = (n: number) => String(n).padStart(2, '0');
    return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

export interface LimitsSettingsCardProps {
    settings: FormSettingsDto;
    readOnly: boolean;
    onPatchSettings: (patch: Partial<FormSettingsDto>) => void;
}

export function LimitsSettingsCard({
    settings,
    readOnly,
    onPatchSettings,
}: LimitsSettingsCardProps) {
    const capModes: ReadonlyArray<{ key: FormCapMode; label: string }> = settings.entryScoped
        ? [
              { key: 'unlimited', label: 'Unlimited' },
              { key: 'per_entry', label: 'Per entry' },
              { key: 'total', label: 'Total' },
              { key: 'daily', label: 'Daily' },
              { key: 'weekly', label: 'Weekly' },
              { key: 'monthly', label: 'Monthly' },
          ]
        : [
              { key: 'unlimited', label: 'Unlimited' },
              { key: 'total', label: 'Total' },
              { key: 'daily', label: 'Daily' },
              { key: 'weekly', label: 'Weekly' },
              { key: 'monthly', label: 'Monthly' },
          ];

    return (
        <section className="overflow-hidden rounded-xl border border-border bg-surface">
            <div className="border-b border-border px-5 py-3.5">
                <h2 className="text-[14px] font-semibold text-ink">Access, scope &amp; limits</h2>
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
                                onPatchSettings({
                                    entryScoped: checked,
                                    limits:
                                        !checked && settings.limits.cap_mode === 'per_entry'
                                            ? { ...settings.limits, cap_mode: 'total' }
                                            : settings.limits,
                                })
                            }
                            className="data-[state=checked]:bg-signal"
                        />
                    </div>
                </SettingRow>

                <SettingRow label="Require sign-in" help="Only signed-in people can submit">
                    <div className="flex justify-end">
                        <Switch
                            disabled={readOnly}
                            checked={settings.requireLogin}
                            onCheckedChange={(checked) =>
                                onPatchSettings({ requireLogin: checked })
                            }
                            className="data-[state=checked]:bg-signal"
                        />
                    </div>
                </SettingRow>

                <SettingRow label="Submission cap">
                    <div className="flex flex-wrap items-center justify-end gap-2">
                        <div className="inline-flex flex-wrap rounded-md border border-border bg-subtle p-0.5">
                            {capModes.map((m) => (
                                <button
                                    key={m.key}
                                    type="button"
                                    disabled={readOnly}
                                    onClick={() =>
                                        onPatchSettings({
                                            limits: {
                                                ...settings.limits,
                                                cap_mode: m.key,
                                                cap_count:
                                                    m.key === 'unlimited'
                                                        ? null
                                                        : (settings.limits.cap_count ?? 100),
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
                                    onPatchSettings({
                                        limits: {
                                            ...settings.limits,
                                            cap_count: Math.max(1, Number(e.target.value) || 1),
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
                            value={isoToLocalDatetimeInput(settings.limits.opens_at)}
                            onChange={(e) => {
                                const parsed = e.target.value ? new Date(e.target.value) : null;
                                onPatchSettings({
                                    limits: {
                                        ...settings.limits,
                                        opens_at:
                                            parsed && !Number.isNaN(parsed.getTime())
                                                ? parsed.toISOString()
                                                : null,
                                    },
                                });
                            }}
                            className="w-56 font-mono text-xs"
                        />
                    </div>
                </SettingRow>

                <SettingRow label="Closes" help="Date and time">
                    <div className="flex justify-end">
                        <Input
                            type="datetime-local"
                            disabled={readOnly}
                            value={isoToLocalDatetimeInput(settings.limits.closes_at)}
                            onChange={(e) => {
                                const parsed = e.target.value ? new Date(e.target.value) : null;
                                onPatchSettings({
                                    limits: {
                                        ...settings.limits,
                                        closes_at:
                                            parsed && !Number.isNaN(parsed.getTime())
                                                ? parsed.toISOString()
                                                : null,
                                    },
                                });
                            }}
                            className="w-56 font-mono text-xs"
                        />
                    </div>
                </SettingRow>
            </div>
        </section>
    );
}
