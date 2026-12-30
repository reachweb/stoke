import { SettingRow } from '@/components/forms/settings/AutomagicSettingsCard';
import { Switch } from '@/components/ui/switch';
import { cn } from '@/lib/utils';
import type { FormSettingsDto, IpStorageMode } from '@/types/forms';

export interface PrivacySettingsCardProps {
    settings: FormSettingsDto;
    readOnly: boolean;
    onPatchSettings: (patch: Partial<FormSettingsDto>) => void;
}

export function PrivacySettingsCard({
    settings,
    readOnly,
    onPatchSettings,
}: PrivacySettingsCardProps) {
    return (
        <section className="overflow-hidden rounded-xl border border-border bg-surface">
            <div className="border-b border-border px-5 py-3.5">
                <h2 className="text-[14px] font-semibold text-ink">Storage &amp; privacy</h2>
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
                            onCheckedChange={(checked) => onPatchSettings({ store: checked })}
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
                                onPatchSettings({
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
                                        onPatchSettings({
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
    );
}
