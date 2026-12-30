import * as React from 'react';
import { Head, router, usePage } from '@inertiajs/react';
import { Trash2 } from 'lucide-react';
import { toast } from 'sonner';
import { FormWorkspaceHeader } from '@/components/forms/FormWorkspaceHeader';
import { AutomagicSettingsCard } from '@/components/forms/settings/AutomagicSettingsCard';
import { LimitsSettingsCard } from '@/components/forms/settings/LimitsSettingsCard';
import { PrivacySettingsCard } from '@/components/forms/settings/PrivacySettingsCard';
import { SpamSettingsCard } from '@/components/forms/settings/SpamSettingsCard';
import { UnsavedChangesDialog } from '@/components/forms/UnsavedChangesDialog';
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
import { useSaveScope } from '@/hooks/useHotkeys';
import { useUnsavedChangesGuard } from '@/hooks/useUnsavedChangesGuard';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch, sanitizeRelativeCpPrefix } from '@/lib/csrf';
import type { FormSettingsDto, FormWorkspaceHeaderDto } from '@/types/forms';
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

/**
 * Form Settings & Automagic URL tab (`T11.7`), implementing Paraframe `F8` (`frame:wn20q2mqnv`):
 * 5 white bordered cards in an 820px centered column.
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
    const [deleteOpen, setDeleteOpen] = React.useState(false);
    const [deleting, setDeleting] = React.useState(false);

    const readOnly = !workspace.canManage;
    const automagicUrl = `${publicBaseUrl}/f/${workspace.handle}`;

    const patchSettings = React.useCallback((patch: Partial<FormSettingsDto>) => {
        setSettings((prev) => ({ ...prev, ...patch }));
        setDirty(true);
    }, []);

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

    const navGuard = useUnsavedChangesGuard(dirty);

    const copyText = React.useCallback(async (text: string, label: string) => {
        try {
            await navigator.clipboard.writeText(text);
            toast.success(`Copied ${label}`);
        } catch {
            toast.error('Could not copy to clipboard.');
        }
    }, []);

    const handleDeleteForm = async () => {
        if (deleting) return;
        setDeleting(true);
        try {
            const resp = await cpFetch(`${cpPrefix}/forms/${workspace.handle}`, {
                method: 'DELETE',
                headers: buildJsonHeaders(),
                body: JSON.stringify({ expectedEtag: etag }),
            });
            const data = (await resp.json().catch(() => ({}))) as { message?: string };
            if (!resp.ok) {
                toast.error(data.message ?? 'Could not delete form.');
                return;
            }
            toast.success(`Deleted form "${workspace.title}".`);
            navGuard.allowNextNavigation();
            setDeleteOpen(false);
            router.visit(`${cpPrefix}/forms`);
        } catch {
            toast.error('Network error while deleting form.');
        } finally {
            setDeleting(false);
        }
    };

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
                <AutomagicSettingsCard
                    handle={workspace.handle}
                    settings={settings}
                    automagicUrl={automagicUrl}
                    embedSnippet={embedSnippet}
                    afterMode={afterMode}
                    readOnly={readOnly}
                    onAfterModeChange={(mode) => {
                        setAfterMode(mode);
                        setDirty(true);
                    }}
                    onPatchSettings={patchSettings}
                    onCopyText={(text, label) => void copyText(text, label)}
                />

                <LimitsSettingsCard
                    settings={settings}
                    readOnly={readOnly}
                    onPatchSettings={patchSettings}
                />

                <PrivacySettingsCard
                    settings={settings}
                    readOnly={readOnly}
                    onPatchSettings={patchSettings}
                />

                <SpamSettingsCard
                    settings={settings}
                    captchaEnvStatus={captchaEnvStatus}
                    readOnly={readOnly}
                    onPatchSettings={patchSettings}
                />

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

            <AlertDialog
                open={deleteOpen}
                onOpenChange={(next) => {
                    if (!deleting) setDeleteOpen(next);
                }}
            >
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>Delete “{workspace.title}”?</AlertDialogTitle>
                        <AlertDialogDescription>
                            This permanently deletes{' '}
                            <code className="font-mono">{workspace.handle}</code>, its Blueprint,
                            and all {workspace.submissionsCount} stored submissions and uploaded
                            files.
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

            <UnsavedChangesDialog
                open={Boolean(navGuard.pendingNavUrl)}
                onCancel={navGuard.cancelLeave}
                onConfirmLeave={navGuard.confirmLeave}
            />
        </StudioLayout>
    );
}
